import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/models/topology_models.dart';
import 'package:netmonitor_app/features/network/pages/device_detail_page.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/topology_provider.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/topology/widgets/inspector/topology_edge_inspector.dart';
import 'package:netmonitor_app/features/network/topology/widgets/inspector/topology_node_inspector.dart';
import 'package:netmonitor_app/features/network/widgets/device_detail/device_detail_actions_bar.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'test-token',
    user: AuthUser(
      id: 1,
      fullName: 'Admin',
      email: 'admin@local',
      role: UserRole.admin,
    ),
  );
}

class _ViewerAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'test-token',
    user: AuthUser(
      id: 2,
      fullName: 'Leitor',
      email: 'viewer@local',
      role: UserRole.viewer,
    ),
  );
}

class _StubAreasNotifier extends AreasNotifier {
  @override
  AreasState build() => const AreasState();
}

class _StubTopologyNotifier extends TopologyNotifier {
  @override
  TopologyState build() => const TopologyState();
}

class _StubDevicesNotifier extends DevicesNotifier {
  @override
  DevicesState build() => const DevicesState();

  @override
  Future<void> fetchDevices({int? siteId, int? networkId}) async {}
}

class _StubWifiClientsNotifier extends WifiClientsNotifier {
  @override
  WifiClientsState build() => const WifiClientsState();
}

class _StubDeviceDetailNotifier extends DeviceDetailNotifier {
  _StubDeviceDetailNotifier(this._initial);

  final DeviceDetailState _initial;

  @override
  DeviceDetailState build() => _initial;

  @override
  Future<void> loadDeviceDetails(int id) async {}
}

const TopologyNodeModel _sampleRouterNode = TopologyNodeModel(
  id: 1,
  name: 'Borda-CCR-Principal',
  type: 'router',
  status: 'online',
  siteId: 1,
  siteName: 'Matriz São Paulo',
  ipAddress: '10.10.0.1',
  vendor: 'MikroTik',
  model: 'CCR2004-16G-2S+',
  interfaceCount: 2,
  snmpEnabled: true,
  cpuPercent: 28,
  memoryPercent: 45,
);

const TopologyNodeModel _sampleNeighborNode = TopologyNodeModel(
  id: 2,
  name: 'Switch-Core',
  type: 'switch',
  status: 'online',
  ipAddress: '10.10.0.2',
);

const TopologyNodeModel _sampleUnmanagedSwitchNode = TopologyNodeModel(
  id: 3,
  name: 'Switch-Sala-Reuniao',
  type: 'unmanaged_switch',
  status: 'online',
  siteId: 1,
  siteName: 'Matriz São Paulo',
);

const TopologyNodeModel _sampleSystemNode = TopologyNodeModel(
  id: 99,
  name: 'Servidor NetMonitor',
  type: 'server',
  status: 'online',
  ipAddress: '127.0.0.1',
  isSystem: true,
);

const List<TopologyEdgeModel> _sampleEdges = <TopologyEdgeModel>[
  TopologyEdgeModel(
    id: 10,
    sourceDeviceId: 1,
    targetDeviceId: 2,
    sourceDeviceName: 'Borda-CCR-Principal',
    targetDeviceName: 'Switch-Core',
    sourceInterfaceName: 'sfp-sfpplus1',
    targetInterfaceName: 'eth24',
    linkType: 'fiber',
    discoveryMethod: 'lldp',
    status: 'up',
    speedBps: 10000000000,
    confirmed: true,
  ),
];

DeviceModel _sampleDevice({
  bool hasIp = true,
  bool snmpEnabled = true,
  bool isSystem = false,
}) {
  return DeviceModel(
    id: 10,
    name: 'MikroTik CCR2004 Principal',
    type: 'router',
    status: 'online',
    ipAddress: hasIp ? '10.10.0.1' : null,
    macAddress: 'DC:2C:6E:00:00:01',
    vendor: 'MikroTik',
    model: 'CCR2004',
    snmpEnabled: snmpEnabled,
    isSystem: isSystem,
    site: const DeviceRef(id: 1, name: 'Matriz São Paulo'),
  );
}

void _setViewport(WidgetTester tester, Size size) {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

void main() {
  group('TopologyNodeInspectorCard & TopologyNodeInspectorBody UX', () {
    testWidgets(
      'Renders primary actions without horizontal scrolling or clipping across narrow & wide inspector widths in Dark & Light themes',
      (tester) async {
        for (final cardWidth in const <double>[280, 300, 340, 360, 420]) {
          for (final theme in <ThemeData>[AppTheme.dark(), AppTheme.light()]) {
            _setViewport(tester, Size(cardWidth + 80, 820));

            await tester.pumpWidget(
              ProviderScope(
                overrides: <Override>[
                  authProvider.overrideWith(_AdminAuthNotifier.new),
                  topologyProvider.overrideWith(_StubTopologyNotifier.new),
                  devicesProvider.overrideWith(_StubDevicesNotifier.new),
                  topologyNodeInterfacesProvider.overrideWith(
                    (ref, deviceId) async => const <DeviceInterfaceModel>[],
                  ),
                ],
                child: MaterialApp(
                  theme: theme,
                  home: Scaffold(
                    body: Center(
                      child: SizedBox(
                        width: cardWidth,
                        height: 760,
                        child: TopologyNodeInspectorCard(
                          node: _sampleRouterNode,
                          allNodes: const <TopologyNodeModel>[
                            _sampleRouterNode,
                            _sampleNeighborNode,
                          ],
                          allEdges: _sampleEdges,
                          pluginActions: const <TopologyPluginActionModel>[],
                          canWrite: true,
                          pingLoading: false,
                          onClose: () {},
                          onQuickPing: () {},
                          onDismissPing: () {},
                          onOpenDetails: () {},
                          onTracePathFromNode: () {},
                          onTraceUpstream: () {},
                          onTraceroute: () {},
                          onStartLinkTest: () {},
                          onNewLinkFromNode: () {},
                          onConnectOnMapFromNode: () {},
                          onEditDevice: () {},
                          onOpenPluginsTab: () {},
                          onFocusNeighbor: (_) {},
                          onInspectEdge: (_) {},
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            );
            await tester.pumpAndSettle();

            expect(
              tester.takeException(),
              isNull,
              reason:
                  'Zero overflow expected at width=$cardWidth (${theme.brightness})',
            );

            // Garante ausência de rolagem horizontal na barra de ações e uso do componente compartilhado
            expect(find.byType(AdaptiveActionsBar), findsOneWidget);
            expect(find.byType(OverflowActionsMenuButton), findsOneWidget);
            final horizontalScrolls = tester
                .widgetList<SingleChildScrollView>(
                  find.descendant(
                    of: find.byType(TopologyNodeInspectorBody),
                    matching: find.byType(SingleChildScrollView),
                  ),
                )
                .where((s) => s.scrollDirection == Axis.horizontal);
            expect(horizontalScrolls, isEmpty);

            final cardRect = tester.getRect(
              find.byType(TopologyNodeInspectorCard),
            );
            for (final label in const <String>[
              'Detalhes',
              'Ping rápido',
              'Traceroute',
              'Traçar caminho',
              'Mais ações',
            ]) {
              final finder = find.text(label);
              expect(
                finder,
                findsOneWidget,
                reason: '$label must be visible at width=$cardWidth',
              );
              final rect = tester.getRect(finder);
              expect(
                rect.left,
                greaterThanOrEqualTo(cardRect.left),
                reason: '$label left edge clipped at width=$cardWidth',
              );
              expect(
                rect.right,
                lessThanOrEqualTo(cardRect.right),
                reason: '$label right edge clipped at width=$cardWidth',
              );
            }
          }
        }
      },
    );

    testWidgets(
      'Fires all primary and secondary action callbacks including AI assistant drawer',
      (tester) async {
        _setViewport(tester, const Size(500, 840));
        final fired = <String>[];
        late ProviderContainer container;

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              topologyProvider.overrideWith(_StubTopologyNotifier.new),
              devicesProvider.overrideWith(_StubDevicesNotifier.new),
              aiDrawerBuilderProvider.overrideWith(
                (ref) =>
                    (_) => const SizedBox.shrink(),
              ),
              topologyNodeInterfacesProvider.overrideWith(
                (ref, deviceId) async => const <DeviceInterfaceModel>[],
              ),
            ],
            child: Consumer(
              builder: (context, ref, _) {
                container = ProviderScope.containerOf(context);
                return MaterialApp(
                  theme: AppTheme.dark(),
                  home: Scaffold(
                    body: SizedBox(
                      width: 360,
                      height: 800,
                      child: TopologyNodeInspectorCard(
                        node: _sampleRouterNode,
                        allNodes: const <TopologyNodeModel>[
                          _sampleRouterNode,
                          _sampleNeighborNode,
                        ],
                        allEdges: _sampleEdges,
                        pluginActions: const <TopologyPluginActionModel>[],
                        canWrite: true,
                        pingLoading: false,
                        onClose: () => fired.add('close'),
                        onQuickPing: () => fired.add('quick_ping'),
                        onDismissPing: () {},
                        onOpenDetails: () => fired.add('details'),
                        onTracePathFromNode: () => fired.add('trace_path'),
                        onTraceUpstream: () => fired.add('trace_upstream'),
                        onTraceroute: () => fired.add('traceroute'),
                        onStartLinkTest: () => fired.add('link_test'),
                        onNewLinkFromNode: () => fired.add('new_link'),
                        onConnectOnMapFromNode: () =>
                            fired.add('connect_on_map'),
                        onEditDevice: () => fired.add('edit_device'),
                        onOpenPluginsTab: () {},
                        onFocusNeighbor: (_) {},
                        onInspectEdge: (_) {},
                      ),
                    ),
                  ),
                );
              },
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Ações primárias acessíveis diretamente com 1 clique
        for (final entry in const <(String, String)>[
          ('Detalhes', 'details'),
          ('Ping rápido', 'quick_ping'),
          ('Traceroute', 'traceroute'),
          ('Traçar caminho', 'trace_path'),
        ]) {
          await tester.tap(find.text(entry.$1));
          await tester.pumpAndSettle();
          expect(fired, contains(entry.$2));
        }

        // Ações secundárias categorizadas via "Mais ações"
        for (final entry in const <(String, String)>[
          ('Até a raiz', 'trace_upstream'),
          ('Testar enlace', 'link_test'),
          ('Conectar no mapa', 'connect_on_map'),
          ('Novo link', 'new_link'),
          ('Editar', 'edit_device'),
        ]) {
          await tester.tap(
            find.byKey(const ValueKey<String>('node-inspector-more-actions')),
          );
          await tester.pumpAndSettle();
          expect(find.text(entry.$1), findsOneWidget);
          await tester.tap(find.text(entry.$1));
          await tester.pumpAndSettle();
          expect(fired, contains(entry.$2));
        }

        // Perguntar à IA abre o drawer de IA via aiDrawerOpenProvider
        expect(container.read(aiDrawerOpenProvider), isFalse);
        await tester.tap(
          find.byKey(const ValueKey<String>('node-inspector-more-actions')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Perguntar à IA'));
        await tester.pumpAndSettle();
        expect(container.read(aiDrawerOpenProvider), isTrue);
      },
    );

    testWidgets(
      'Respects viewer role, hasIp=false, isSystem=true and denied diagnostics cleanly',
      (tester) async {
        _setViewport(tester, const Size(420, 820));

        // 1) Quem só consulta, sem IA -> sem menu redundante nem diagnóstico que o servidor recusa, Até a raiz e Testar enlace diretos
        await tester.pumpWidget(
          ProviderScope(
            // Sem a chave, o escopo anterior seria reaproveitado com o papel dele.
            key: const ValueKey<String>('cenario-1'),
            overrides: <Override>[
              authProvider.overrideWith(_ViewerAuthNotifier.new),
              topologyProvider.overrideWith(_StubTopologyNotifier.new),
              devicesProvider.overrideWith(_StubDevicesNotifier.new),
              topologyNodeInterfacesProvider.overrideWith(
                (ref, deviceId) async => const <DeviceInterfaceModel>[],
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: Scaffold(
                body: SizedBox(
                  width: 360,
                  height: 780,
                  child: TopologyNodeInspectorCard(
                    node: _sampleRouterNode,
                    allNodes: const <TopologyNodeModel>[_sampleRouterNode],
                    allEdges: const <TopologyEdgeModel>[],
                    pluginActions: const <TopologyPluginActionModel>[],
                    pingLoading: false,
                    canWrite: false,
                    onClose: () {},
                    onQuickPing: () {},
                    onDismissPing: () {},
                    onOpenDetails: () {},
                    onTracePathFromNode: () {},
                    onTraceUpstream: () {},
                    onTraceroute: () {},
                    onStartLinkTest: () {},
                    onNewLinkFromNode: () {},
                    onConnectOnMapFromNode: () {},
                    onEditDevice: () {},
                    onOpenPluginsTab: () {},
                    onFocusNeighbor: (_) {},
                    onInspectEdge: (_) {},
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pump();

        expect(tester.takeException(), isNull);
        expect(find.text('Detalhes'), findsOneWidget);
        expect(find.text('Ping rápido'), findsNothing);
        expect(find.text('Traceroute'), findsNothing);
        expect(find.text('Traçar caminho'), findsOneWidget);
        expect(find.text('Até a raiz'), findsOneWidget);
        expect(find.text('Testar enlace'), findsOneWidget);
        expect(find.text('Mais ações'), findsNothing);
        expect(find.text('Editar'), findsNothing);
        expect(find.text('Novo link'), findsNothing);
        expect(find.text('Conectar no mapa'), findsNothing);

        // 2) Switch não gerenciado sem IP -> oculta Ping rápido e Traceroute
        await tester.pumpWidget(
          ProviderScope(
            key: const ValueKey<String>('cenario-2'),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              topologyProvider.overrideWith(_StubTopologyNotifier.new),
              devicesProvider.overrideWith(_StubDevicesNotifier.new),
              topologyNodeInterfacesProvider.overrideWith(
                (ref, deviceId) async => const <DeviceInterfaceModel>[],
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: SizedBox(
                  width: 360,
                  height: 780,
                  child: TopologyNodeInspectorCard(
                    node: _sampleUnmanagedSwitchNode,
                    allNodes: const <TopologyNodeModel>[
                      _sampleUnmanagedSwitchNode,
                    ],
                    allEdges: const <TopologyEdgeModel>[],
                    pluginActions: const <TopologyPluginActionModel>[],
                    canWrite: true,
                    pingLoading: false,
                    onClose: () {},
                    onQuickPing: () {},
                    onDismissPing: () {},
                    onOpenDetails: () {},
                    onTracePathFromNode: () {},
                    onTraceUpstream: () {},
                    onTraceroute: () {},
                    onStartLinkTest: () {},
                    onNewLinkFromNode: () {},
                    onConnectOnMapFromNode: () {},
                    onEditDevice: () {},
                    onOpenPluginsTab: () {},
                    onFocusNeighbor: (_) {},
                    onInspectEdge: (_) {},
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Detalhes'), findsOneWidget);
        expect(find.text('Traçar caminho'), findsOneWidget);
        expect(find.text('Ping rápido'), findsNothing);
        expect(find.text('Traceroute'), findsNothing);
        expect(find.text('Mais ações'), findsOneWidget);

        // 3) Nó de sistema (isSystem=true) com IP -> oculta Ping rápido e Editar, mantém Traceroute
        await tester.pumpWidget(
          ProviderScope(
            key: const ValueKey<String>('cenario-3'),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              topologyProvider.overrideWith(_StubTopologyNotifier.new),
              devicesProvider.overrideWith(_StubDevicesNotifier.new),
              topologyNodeInterfacesProvider.overrideWith(
                (ref, deviceId) async => const <DeviceInterfaceModel>[],
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: SizedBox(
                  width: 360,
                  height: 780,
                  child: TopologyNodeInspectorCard(
                    node: _sampleSystemNode,
                    allNodes: const <TopologyNodeModel>[_sampleSystemNode],
                    allEdges: const <TopologyEdgeModel>[],
                    pluginActions: const <TopologyPluginActionModel>[],
                    canWrite: true,
                    pingLoading: false,
                    onClose: () {},
                    onQuickPing: () {},
                    onDismissPing: () {},
                    onOpenDetails: () {},
                    onTracePathFromNode: () {},
                    onTraceUpstream: () {},
                    onTraceroute: () {},
                    onStartLinkTest: () {},
                    onNewLinkFromNode: () {},
                    onConnectOnMapFromNode: () {},
                    onEditDevice: () {},
                    onOpenPluginsTab: () {},
                    onFocusNeighbor: (_) {},
                    onInspectEdge: (_) {},
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Detalhes'), findsOneWidget);
        expect(find.text('Traceroute'), findsOneWidget);
        expect(find.text('Traçar caminho'), findsOneWidget);
        expect(find.text('Ping rápido'), findsNothing);

        await tester.tap(
          find.byKey(const ValueKey<String>('node-inspector-more-actions')),
        );
        await tester.pumpAndSettle();
        expect(find.text('Até a raiz'), findsOneWidget);
        expect(find.text('Novo link'), findsOneWidget);
        expect(find.text('Editar'), findsNothing);
      },
    );
  });

  group('TopologyEdgeInspectorCard & Sheet UX (BAIXA #6)', () {
    const macFdbEdge = TopologyEdgeModel(
      id: 42,
      sourceDeviceId: 1,
      targetDeviceId: 2,
      sourceDeviceName: 'Borda-CCR-Principal',
      targetDeviceName: 'Switch-Core',
      sourceInterfaceName: 'ether2',
      targetInterfaceName: 'ether1',
      linkType: 'ethernet',
      discoveryMethod: 'mac_fdb',
      status: 'up',
      speedBps: 1000000000,
    );

    const staleMacFdbEdge = TopologyEdgeModel(
      id: 43,
      sourceDeviceId: 1,
      targetDeviceId: 2,
      sourceDeviceName: 'Borda-CCR-Principal',
      targetDeviceName: 'Switch-Core',
      linkType: 'wireless',
      discoveryMethod: 'mac_fdb',
      status: 'up',
      stale: true,
    );

    testWidgets(
      'Renders discovery method exactly once for mac_fdb edge without redundant MAC / FDB chip, and keeps Obsoleto chip when stale',
      (tester) async {
        for (final theme in <ThemeData>[AppTheme.dark(), AppTheme.light()]) {
          _setViewport(tester, const Size(440, 820));

          await tester.pumpWidget(
            ProviderScope(
              overrides: <Override>[
                authProvider.overrideWith(_AdminAuthNotifier.new),
                topologyProvider.overrideWith(_StubTopologyNotifier.new),
              ],
              child: MaterialApp(
                theme: theme,
                home: Scaffold(
                  body: Center(
                    child: SizedBox(
                      width: 360,
                      height: 760,
                      child: TopologyEdgeInspectorCard(
                        edge: macFdbEdge,
                        allNodes: const <TopologyNodeModel>[
                          _sampleRouterNode,
                          _sampleNeighborNode,
                        ],
                        canWrite: true,
                        onClose: () {},
                        onFocusNode: (_) {},
                        onStartLinkTest: () {},
                        onConfirmLink: () {},
                        onEditLink: () {},
                        onDeleteLink: () {},
                      ),
                    ),
                  ),
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();

          expect(tester.takeException(), isNull);
          // Método de descoberta aparece EXATAMENTE 1 vez (não 3x) e sem chip redundante "MAC / FDB"
          expect(find.text('Descoberto por MAC (FDB)'), findsOneWidget);
          expect(find.text('MAC / FDB'), findsNothing);
          // Meio físico aparece no cabeçalho exatamente 1 vez (sem repetir na tabela)
          expect(find.text('Cabo Ethernet'), findsOneWidget);
          expect(find.text('Automático'), findsOneWidget);
          expect(find.text('Obsoleto'), findsNothing);

          // Quando stale == true, o chip Obsoleto continua visível e sem MAC / FDB
          await tester.pumpWidget(
            ProviderScope(
              overrides: <Override>[
                authProvider.overrideWith(_AdminAuthNotifier.new),
                topologyProvider.overrideWith(_StubTopologyNotifier.new),
              ],
              child: MaterialApp(
                theme: theme,
                home: Scaffold(
                  body: Center(
                    child: SizedBox(
                      width: 360,
                      height: 760,
                      child: TopologyEdgeInspectorCard(
                        edge: staleMacFdbEdge,
                        allNodes: const <TopologyNodeModel>[
                          _sampleRouterNode,
                          _sampleNeighborNode,
                        ],
                        canWrite: true,
                        onClose: () {},
                        onFocusNode: (_) {},
                        onStartLinkTest: () {},
                        onConfirmLink: () {},
                        onEditLink: () {},
                        onDeleteLink: () {},
                      ),
                    ),
                  ),
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();

          expect(tester.takeException(), isNull);
          expect(find.text('Descoberto por MAC (FDB)'), findsOneWidget);
          expect(find.text('MAC / FDB'), findsNothing);
          expect(find.text('Sem fio / rádio'), findsOneWidget);
          expect(find.text('Obsoleto'), findsOneWidget);
        }
      },
    );

    testWidgets(
      'Mobile showTopologyEdgeInspectorSheet displays status + link kind in subtitle and discovery method once in body',
      (tester) async {
        _setViewport(tester, const Size(360, 800));

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              topologyProvider.overrideWith(_StubTopologyNotifier.new),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: Builder(
                  builder: (ctx) => FilledButton(
                    onPressed: () => showTopologyEdgeInspectorSheet(
                      context: ctx,
                      edge: macFdbEdge,
                      allNodes: const <TopologyNodeModel>[
                        _sampleRouterNode,
                        _sampleNeighborNode,
                      ],
                      canWrite: true,
                      onFocusNode: (_) {},
                      onStartLinkTest: () {},
                      onConfirmLink: () {},
                      onEditLink: () {},
                      onDeleteLink: () {},
                    ),
                    child: const Text('Abrir enlace'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Abrir enlace'));
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Cabo Ethernet'), findsOneWidget);
        // A situação é ao vivo e fica no corpo, não no subtítulo fixo.
        expect(find.text('Ativo'), findsOneWidget);
        expect(find.text('Descoberto por MAC (FDB)'), findsOneWidget);
        expect(find.text('MAC / FDB'), findsNothing);
      },
    );
  });

  group('DeviceDetailPage & DeviceDetailActionsBar UX', () {
    testWidgets(
      'Desktop DeviceDetailPage renders clear visual hierarchy, frequency order, separated destructive Delete, and zero overflow in Dark & Light themes',
      (tester) async {
        for (final size in const <Size>[
          Size(1280, 800),
          Size(720, 800),
          Size(680, 800),
        ]) {
          for (final theme in <ThemeData>[AppTheme.dark(), AppTheme.light()]) {
            _setViewport(tester, size);
            final detailState = DeviceDetailState(device: _sampleDevice());

            await tester.pumpWidget(
              ProviderScope(
                overrides: <Override>[
                  authProvider.overrideWith(_AdminAuthNotifier.new),
                  areasProvider.overrideWith(_StubAreasNotifier.new),
                  devicesProvider.overrideWith(_StubDevicesNotifier.new),
                  wifiClientsProvider.overrideWith(
                    _StubWifiClientsNotifier.new,
                  ),
                  deviceDetailProvider.overrideWith(
                    () => _StubDeviceDetailNotifier(detailState),
                  ),
                ],
                child: MaterialApp(
                  theme: theme,
                  home: Scaffold(
                    body: Padding(
                      padding: size.width == 680
                          ? EdgeInsets.zero
                          : const EdgeInsets.all(16),
                      child: const DeviceDetailPage(deviceId: 10),
                    ),
                  ),
                ),
              ),
            );
            await tester.pumpAndSettle();

            expect(
              tester.takeException(),
              isNull,
              reason:
                  'Zero overflow expected on desktop $size (${theme.brightness})',
            );
            expect(find.byType(AdaptiveActionsBar), findsOneWidget);
            expect(
              find.byKey(
                const ValueKey<String>('device-detail-actions-desktop'),
              ),
              findsOneWidget,
            );

            // Todas as ações visíveis sem corte
            for (final label in const <String>[
              'Ping rápido',
              'Traceroute',
              'Playbook',
              'Port Scan',
              'Testar enlace',
              'Poll SNMP',
              'Escanear SNMP',
              'Editar',
              'Excluir',
            ]) {
              expect(find.text(label), findsOneWidget);
            }

            // Ordem por frequência: Ping rápido -> Traceroute -> Playbook (mesma linha ou quebra limpa no Wrap)
            final pingRect = tester.getRect(find.text('Ping rápido'));
            final traceRect = tester.getRect(find.text('Traceroute'));
            final playbookRect = tester.getRect(find.text('Playbook'));
            final deleteBtnRect = tester.getRect(
              find.ancestor(
                of: find.text('Excluir'),
                matching: find.byType(OutlinedButton),
              ),
            );
            final actionsWrapRect = tester.getRect(
              find.descendant(
                of: find.byKey(
                  const ValueKey<String>('device-detail-actions-desktop'),
                ),
                matching: find.byType(Wrap),
              ),
            );
            expect(pingRect.left, lessThan(traceRect.left));
            if ((traceRect.top - playbookRect.top).abs() < 4.0) {
              expect(traceRect.left, lessThan(playbookRect.left));
            } else {
              expect(traceRect.top, lessThan(playbookRect.top));
            }
            // Destrutiva Excluir separada na coluna direita, fora do Wrap operacional
            expect(
              deleteBtnRect.left,
              greaterThanOrEqualTo(actionsWrapRect.right),
            );

            // Hierarquia visual: Ping rápido = FilledButton, Excluir = OutlinedButton com cor error
            expect(
              find.ancestor(
                of: find.text('Ping rápido'),
                matching: find.byType(FilledButton),
              ),
              findsOneWidget,
            );
            expect(
              find.ancestor(
                of: find.text('Excluir'),
                matching: find.byType(OutlinedButton),
              ),
              findsOneWidget,
            );
          }
        }
      },
    );

    testWidgets(
      'Compact DeviceDetailPage (420px, 390px, 360px, 320px, 280px) exposes Editar directly in 1 tap without duplicating it in Mais ações and with zero overflow',
      (tester) async {
        for (final width in const <double>[420, 390, 360, 320, 280]) {
          for (final theme in <ThemeData>[AppTheme.dark(), AppTheme.light()]) {
            _setViewport(tester, Size(width, 844));
            final detailState = DeviceDetailState(device: _sampleDevice());

            await tester.pumpWidget(
              ProviderScope(
                overrides: <Override>[
                  authProvider.overrideWith(_AdminAuthNotifier.new),
                  areasProvider.overrideWith(_StubAreasNotifier.new),
                  devicesProvider.overrideWith(_StubDevicesNotifier.new),
                  wifiClientsProvider.overrideWith(
                    _StubWifiClientsNotifier.new,
                  ),
                  deviceDetailProvider.overrideWith(
                    () => _StubDeviceDetailNotifier(detailState),
                  ),
                ],
                child: MaterialApp(
                  theme: theme,
                  home: const Scaffold(
                    body: Padding(
                      padding: EdgeInsets.all(12),
                      child: DeviceDetailPage(deviceId: 10),
                    ),
                  ),
                ),
              ),
            );
            await tester.pumpAndSettle();

            expect(
              tester.takeException(),
              isNull,
              reason:
                  'Zero overflow expected on compact width=$width (${theme.brightness})',
            );
            expect(find.byType(AdaptiveActionsBar), findsOneWidget);
            expect(find.byType(OverflowActionsMenuButton), findsOneWidget);
            expect(
              find.byKey(
                const ValueKey<String>('device-detail-actions-compact'),
              ),
              findsOneWidget,
            );
            expect(find.text('Ping rápido'), findsOneWidget);
            if (width >= 320) {
              expect(find.text('Traceroute'), findsOneWidget);
            }
            // BAIXA #7: Editar acessível diretamente em 1 toque sem abrir Mais ações
            expect(
              find.byKey(const ValueKey<String>('device-detail-edit-action')),
              findsOneWidget,
            );
            expect(find.text('Editar').hitTestable(), findsOneWidget);

            // Abre menu "Mais ações" e verifica ações secundárias + Excluir, SEM duplicar Editar
            await tester.tap(
              find.byKey(const ValueKey<String>('device-detail-more-actions')),
            );
            await tester.pumpAndSettle();
            expect(find.text('Playbook'), findsOneWidget);
            expect(find.text('Port Scan'), findsOneWidget);
            expect(find.text('Testar enlace'), findsOneWidget);
            expect(find.text('Poll SNMP'), findsOneWidget);
            expect(find.text('Escanear SNMP'), findsOneWidget);
            expect(find.text('Excluir'), findsOneWidget);
            // Editar continua apenas como botão direto na barra (nunca duplicado no PopupMenuItem)
            expect(find.text('Editar'), findsOneWidget);
            expect(
              find.descendant(
                of: find.byType(PopupMenuItem<String>),
                matching: find.text('Editar'),
              ),
              findsNothing,
            );

            // Fecha popup menu
            await tester.tapAt(const Offset(5, 5));
            await tester.pumpAndSettle();
          }
        }
      },
    );

    testWidgets(
      'Compact DeviceDetailActionsBar triggers onEdit in 1 single tap at 360px and 320px without opening Mais ações',
      (tester) async {
        for (final width in const <double>[360, 320]) {
          _setViewport(tester, Size(width, 640));
          var editTaps = 0;
          var pingTaps = 0;

          await tester.pumpWidget(
            MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: Padding(
                  padding: const EdgeInsets.all(24),
                  child: DeviceDetailActionsBar(
                    device: _sampleDevice(),
                    canWrite: true,
                    canWriteNetwork: true,
                    networkEnabled: true,
                    pollingSnmp: false,
                    isCompact: true,
                    onQuickPing: () => pingTaps += 1,
                    onTraceroute: () {},
                    onPlaybook: () {},
                    onPortScan: () {},
                    onLinkTest: () {},
                    onSnmpPoll: () {},
                    onSnmpScan: () {},
                    onEdit: () => editTaps += 1,
                    onDelete: () {},
                  ),
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();

          expect(tester.takeException(), isNull);
          await tester.tap(find.text('Editar'));
          await tester.pumpAndSettle();
          expect(editTaps, 1);

          await tester.tap(find.text('Ping rápido'));
          await tester.pumpAndSettle();
          expect(pingTaps, 1);
        }
      },
    );

    testWidgets(
      'DeviceDetailActionsBar respects read-only user, pollingSnmp state, and fires every callback',
      (tester) async {
        _setViewport(tester, const Size(1100, 700));
        final fired = <String>[];

        // 1) Read-only: oculta escrita, exclusão e o diagnóstico, que o servidor recusa
        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_ViewerAuthNotifier.new),
              areasProvider.overrideWith(_StubAreasNotifier.new),
              devicesProvider.overrideWith(_StubDevicesNotifier.new),
              wifiClientsProvider.overrideWith(_StubWifiClientsNotifier.new),
              deviceDetailProvider.overrideWith(
                () => _StubDeviceDetailNotifier(
                  DeviceDetailState(device: _sampleDevice()),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: Padding(
                  padding: EdgeInsets.all(16),
                  child: DeviceDetailPage(deviceId: 10),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Ping rápido'), findsNothing);
        expect(find.text('Editar'), findsNothing);
        expect(find.text('Excluir'), findsNothing);
        expect(find.text('Poll SNMP'), findsNothing);
        expect(find.text('Traceroute'), findsNothing);
        expect(find.text('Playbook'), findsNothing);

        // 2) Callbacks + pollingSnmp=true desabilita Poll SNMP
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: Padding(
                padding: const EdgeInsets.all(16),
                child: DeviceDetailActionsBar(
                  device: _sampleDevice(),
                  canWrite: true,
                  canWriteNetwork: true,
                  networkEnabled: true,
                  pollingSnmp: true,
                  isCompact: false,
                  onQuickPing: () => fired.add('ping'),
                  onTraceroute: () => fired.add('traceroute'),
                  onPlaybook: () => fired.add('playbook'),
                  onPortScan: () => fired.add('portscan'),
                  onLinkTest: () => fired.add('link_test'),
                  onSnmpPoll: () => fired.add('snmp_poll'),
                  onSnmpScan: () => fired.add('snmp_scan'),
                  onEdit: () => fired.add('edit'),
                  onDelete: () => fired.add('delete'),
                ),
              ),
            ),
          ),
        );
        await tester.pump();

        final pollBtn = tester.widget<OutlinedButton>(
          find.ancestor(
            of: find.text('Poll SNMP'),
            matching: find.byType(OutlinedButton),
          ),
        );
        expect(pollBtn.onPressed, isNull);

        for (final entry in const <(String, String)>[
          ('Ping rápido', 'ping'),
          ('Traceroute', 'traceroute'),
          ('Playbook', 'playbook'),
          ('Port Scan', 'portscan'),
          ('Testar enlace', 'link_test'),
          ('Escanear SNMP', 'snmp_scan'),
          ('Editar', 'edit'),
          ('Excluir', 'delete'),
        ]) {
          await tester.tap(find.text(entry.$1));
          await tester.pump();
          expect(fired, contains(entry.$2));
        }
      },
    );
  });

  testWidgets('ping em andamento desabilita o botão do inspetor', (
    tester,
  ) async {
    _setViewport(tester, const Size(420, 820));
    await tester.pumpWidget(
      ProviderScope(
        overrides: <Override>[
          authProvider.overrideWith(_AdminAuthNotifier.new),
          topologyProvider.overrideWith(_StubTopologyNotifier.new),
          devicesProvider.overrideWith(_StubDevicesNotifier.new),
          topologyNodeInterfacesProvider.overrideWith(
            (ref, deviceId) async => const <DeviceInterfaceModel>[],
          ),
        ],
        child: MaterialApp(
          theme: AppTheme.light(),
          home: Scaffold(
            body: SizedBox(
              width: 360,
              height: 780,
              child: TopologyNodeInspectorCard(
                node: _sampleRouterNode,
                allNodes: const <TopologyNodeModel>[_sampleRouterNode],
                allEdges: const <TopologyEdgeModel>[],
                pluginActions: const <TopologyPluginActionModel>[],
                canWrite: true,
                pingLoading: true,
                onClose: () {},
                onQuickPing: () {},
                onDismissPing: () {},
                onOpenDetails: () {},
                onTracePathFromNode: () {},
                onTraceUpstream: () {},
                onTraceroute: () {},
                onStartLinkTest: () {},
                onNewLinkFromNode: () {},
                onConnectOnMapFromNode: () {},
                onEditDevice: () {},
                onOpenPluginsTab: () {},
                onFocusNeighbor: (_) {},
                onInspectEdge: (_) {},
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    final pingBtn = tester.widget<FilledButton>(
      find.ancestor(
        of: find.text('Ping rápido'),
        matching: find.byType(FilledButton),
      ),
    );
    expect(pingBtn.onPressed, isNull);
  });
}
